#[cfg(feature = "code_hosting")]
use crate::components::icons::CodeBracketIcon;
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BookOpenIcon, CalendarIcon, CheckIcon, ClockIcon, CopyIcon,
    CpuIcon, EditIcon, ExternalLinkIcon, FlagIcon, Link2Icon, LinkIcon, ListIcon, MailIcon,
    PlusIcon, QrCodeIcon, RefreshIcon, SearchIcon, ShieldIcon, SparklesIcon, StarFilledIcon,
    WavesIcon, XCircleIcon, ZapIcon,
};
use crate::components::modal::ModalSize;
use crate::components::Modal;
use crate::components::stories::{RingSegment, StoryRing};
use crate::components::viewers::profile::cards::render_bio_content;
use crate::components::viewers::profile::trust_sheet::ProfileTrustBadge;
use crate::components::viewers::profile::types::{
    get_avatar_initial, get_display_name, get_username, strip_https, ProfileStoriesState,
};
use crate::components::viewers::profile::ProfileTab;
use crate::components::{
    ExternalIdentitiesSection, FollowersTab, Nip05Badge, PayToChips, ProfileBadgesSection,
    PublishQueueIndicator,
};
use crate::hooks::use_follow_action;
use crate::routes::Route;
use crate::stores::media::{open_lightbox, LightboxImage};
use crate::stores::social::wot_store;
use crate::stores::stories_store::seen;
use crate::stores::ui::settings_store::get_canonical_external_origin;
use crate::stores::{nostr_client, profiles};
use crate::utils::format::{format_npub_short, format_relative_time_or};
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::nips::nip19::ToBech32;
use nostr::types::Timestamp;
use std::collections::HashMap;
use std::time::Duration;

#[component]
#[allow(clippy::too_many_arguments)]
pub(crate) fn ProfileHeader(
    pubkey_hex: String,
    is_own_profile: bool,
    is_authenticated: bool,
    is_blocked: bool,
    profile_data: Signal<Option<nostr::nips::nip01::Metadata>>,
    profile_emojis: Signal<HashMap<String, String>>,
    stories_state: Signal<ProfileStoriesState>,
    metadata_error: Signal<Option<String>>,
    active_tab: Signal<ProfileTab>,
    post_count: Signal<usize>,
    last_active_at: Option<Timestamp>,
    follows_you: Signal<bool>,
    following_count: Signal<usize>,
    followers_count: Signal<usize>,
    mut show_profile_modal: Signal<bool>,
    mut show_dm_dialog: Signal<bool>,
    mut show_info_dialog: Signal<bool>,
    mut show_zap_modal: Signal<bool>,
    mut zap_initial_asset: Signal<Option<crate::services::payments::asset::PaymentAsset>>,
    mut show_add_to_list_modal: Signal<bool>,
    mut show_followers_modal: Signal<bool>,
    mut followers_modal_tab: Signal<FollowersTab>,
    mut followers_modal_wot_only: Signal<bool>,
    mut show_trust_sheet: Signal<bool>,
    mut show_report_modal: Signal<bool>,
    has_code_events: Signal<bool>,
    has_wiki_events: Signal<bool>,
    on_open_stories: EventHandler<Option<usize>>,
    on_refresh: EventHandler<()>,
) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let follow_action = use_follow_action(pubkey_hex.clone());
    let mut follow_hover = use_signal(|| false);
    let mut unblocking = use_signal(|| false);
    let mut copied_npub = use_signal(|| false);

    let active_live = crate::stores::live_store::live_stream_for_host_tracked(&pubkey_hex);
    let story_group = stories_state.read().group.clone();
    let has_active_stories = story_group
        .as_ref()
        .is_some_and(|g| !g.stories.is_empty());

    let npub = crate::utils::nips::nip19::parse_pubkey(&pubkey_hex)
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_else(|| pubkey_hex.clone());
    let short_npub = format_npub_short(&pubkey_hex);

    let meta_opt = profile_data.read().clone();
    let display_name = meta_opt
        .as_ref()
        .map(|m| get_display_name(m, &pubkey_hex))
        .unwrap_or_else(|| short_npub.clone());
    let username = meta_opt
        .as_ref()
        .map(|m| get_username(m, &pubkey_hex))
        .unwrap_or_else(|| short_npub.clone());
    let avatar_url = meta_opt
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let banner_url = meta_opt
        .as_ref()
        .and_then(|m| m.banner.clone())
        .filter(|u| is_valid_http_url(u));
    let has_zap_target = meta_opt.as_ref().is_some_and(|m| {
        m.lud16.as_ref().is_some_and(|s| !s.trim().is_empty())
            || m.lud06.as_ref().is_some_and(|s| !s.trim().is_empty())
    });

    // Enrich displayed follower count with NIP-85 `30382:followers` when available.
    let trust_snapshot = wot_store::get_trust_snapshot_tracked(&pubkey_hex);
    let nip85_followers = trust_snapshot
        .nip85
        .as_ref()
        .and_then(|n| n.followers)
        .unwrap_or(0) as usize;
    let effective_followers = (*followers_count.read()).max(nip85_followers);

    // Follow-authored NIP-56 reports & mutual-follower avatar stack (non-own profiles).
    let follow_reports = if !is_own_profile {
        wot_store::follow_reports_for_pubkey(&pubkey_hex)
    } else {
        Vec::new()
    };
    let (mutual_sample, mutual_total) = if !is_own_profile && wot_store::is_wot_active() {
        wot_store::mutual_followers_of(&pubkey_hex, 3)
    } else {
        (Vec::new(), 0)
    };

    // Story ring segments (computed only when active 24h stories exist).
    let seen_set = if has_active_stories {
        Some(seen::seen_set_tracked())
    } else {
        None
    };
    let story_segments: Vec<RingSegment> = story_group
        .as_ref()
        .map(|g| {
            g.stories
                .iter()
                .map(|s| {
                    if seen_set.as_ref().is_some_and(|set| set.contains(&s.id)) {
                        RingSegment::Seen
                    } else if s.is_private {
                        RingSegment::CloseFriends
                    } else {
                        RingSegment::Unseen
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let has_close_friends_story = story_group
        .as_ref()
        .is_some_and(|g| g.stories.iter().any(|s| s.is_private));

    let npub_for_search = npub.clone();
    let npub_for_copy_pill = npub.clone();
    let avatar_for_menu = avatar_url.clone();
    let avatar_for_zoom = avatar_url.clone();
    let banner_for_zoom = banner_url.clone();
    let pk_for_unblock = pubkey_hex.clone();
    let emojis_map = profile_emojis.read().clone();

    let top_subtitle = if matches!(*active_tab.read(), ProfileTab::Posts) && *post_count.read() > 0
    {
        format!("{} posts", *post_count.read())
    } else {
        format!("@{username}")
    };

    // Avatar inner visual (shared across LIVE, StoryRing, and Standard states).
    let avatar_inner = {
        let initial = meta_opt
            .as_ref()
            .map(get_avatar_initial)
            .unwrap_or_else(|| "?".to_string());
        let is_loading = meta_opt.is_none();
        rsx! {
            if let Some(ref pic) = avatar_url {
                img {
                    src: "{pic}",
                    alt: "{display_name}",
                    class: "w-full h-full object-cover",
                }
            } else if is_loading {
                div { class: "w-full h-full bg-muted animate-pulse" }
            } else {
                div { class: "w-full h-full bg-gradient-to-br from-blue-500 to-blue-600 flex items-center justify-center text-white text-2xl sm:text-3xl font-bold",
                    "{initial}"
                }
            }
        }
    };

    rsx! {
        // Unified 52px frosted ProfileTopBar
        div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
            div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    button {
                        r#type: "button",
                        class: "p-2 -ml-1 hover:bg-accent rounded-full transition text-foreground shrink-0 cursor-pointer",
                        aria_label: "Go back",
                        title: "Back",
                        onclick: move |_| {
                            if nav.can_go_back() {
                                nav.go_back();
                            } else {
                                nav.push(Route::Home {
                                    list: String::new(),
                                });
                            }
                        },
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0",
                        h2 { class: "text-base sm:text-lg font-bold leading-tight truncate",
                            "{display_name}"
                        }
                        p { class: "text-xs text-muted-foreground leading-tight truncate",
                            "{top_subtitle}"
                        }
                    }
                }
                div { class: "flex items-center gap-1 shrink-0",
                    if metadata_error.read().is_some() {
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full hover:bg-accent text-amber-500 transition cursor-pointer",
                            aria_label: "Retry loading profile",
                            title: "Retry loading profile",
                            onclick: move |_| on_refresh.call(()),
                            RefreshIcon { class: "w-4.5 h-4.5".to_string() }
                        }
                    }
                    Link {
                        to: Route::Search {
                            q: format!("from:{npub_for_search} "),
                        },
                        class: "p-2 hover:bg-accent rounded-full text-muted-foreground hover:text-foreground transition",
                        aria_label: "Search posts from this user",
                        title: "Search posts",
                        SearchIcon { class: "w-4.5 h-4.5".to_string() }
                    }
                    div { class: "lg:hidden",
                        PublishQueueIndicator {}
                    }
                    ProfileActionsMenu {
                        pubkey_hex: pubkey_hex.clone(),
                        npub: npub.clone(),
                        avatar_url: avatar_for_menu,
                        is_own_profile,
                        is_authenticated,
                        is_blocked,
                        on_show_info: move |_| show_info_dialog.set(true),
                        on_refresh: move |_| on_refresh.call(()),
                        on_report: move |_| show_report_modal.set(true),
                    }
                }
            }
        }

        // Hero Banner (clickable to zoom in Lightbox; theme-harmonized ambient fallback)
        div { class: "relative overflow-hidden bg-muted/40",
            if let Some(ref banner) = banner_url {
                button {
                    r#type: "button",
                    class: "block w-full h-36 sm:h-48 overflow-hidden cursor-zoom-in group",
                    aria_label: "View profile banner",
                    onclick: move |_| {
                        if let Some(url) = banner_for_zoom.clone() {
                            open_lightbox(
                                vec![LightboxImage::simple(url, Some("Profile banner".to_string()))],
                                0,
                            );
                        }
                    },
                    img {
                        src: "{banner}",
                        class: "w-full h-full object-cover group-hover:scale-[1.01] transition duration-300",
                        alt: "Profile banner",
                    }
                }
            } else if meta_opt.is_some() {
                div { class: "w-full h-36 sm:h-48 relative bg-gradient-to-br from-blue-500/20 via-primary/10 to-muted/60",
                    div { class: "absolute inset-0 bg-[radial-gradient(ellipse_at_top_right,rgba(59,130,246,0.18),transparent_60%)]" }
                }
            } else {
                div { class: "w-full h-36 sm:h-48 bg-muted/60 animate-pulse" }
            }
        }

        // Avatar + Aligned Action Cluster + Identity Block
        div { class: "px-4 pb-3",
            div { class: "flex items-end justify-between gap-3 -mt-12 sm:-mt-14 mb-3 relative z-10",
                // 3-State Living Hero Avatar
                div { class: "relative shrink-0",
                    if let Some(ref live_info) = active_live {
                        {
                            // State 1: LIVE takes top priority (video stream or live audio Nest)
                            let is_audio_nest = live_info.activity_kind
                                == crate::stores::live_store::LiveActivityKind::AudioNest;
                            let ring_class = if is_audio_nest {
                                "block w-24 h-24 sm:w-28 sm:h-28 rounded-full ring-4 ring-violet-500 border-4 border-background bg-card overflow-hidden shadow-md"
                            } else {
                                "block w-24 h-24 sm:w-28 sm:h-28 rounded-full ring-4 ring-red-500 border-4 border-background bg-card overflow-hidden shadow-md"
                            };
                            let pill_class = if is_audio_nest {
                                "px-2.5 py-0.5 rounded-full bg-violet-600 hover:bg-violet-700 text-white text-[10px] font-extrabold uppercase tracking-wide shadow ring-2 ring-background flex items-center gap-1"
                            } else {
                                "px-2.5 py-0.5 rounded-full bg-red-600 hover:bg-red-700 text-white text-[10px] font-extrabold uppercase tracking-wide shadow ring-2 ring-background flex items-center gap-1"
                            };
                            rsx! {
                                div { class: "relative",
                                    Link {
                                        to: Route::AddressViewer {
                                            address: live_info.naddr.clone(),
                                        },
                                        class: ring_class,
                                        {avatar_inner}
                                    }
                                    div { class: "absolute -bottom-1.5 left-1/2 -translate-x-1/2 flex items-center gap-1 whitespace-nowrap",
                                        Link {
                                            to: Route::AddressViewer {
                                                address: live_info.naddr.clone(),
                                            },
                                            class: pill_class,
                                            if is_audio_nest {
                                                WavesIcon { class: "w-3 h-3".to_string() }
                                                "LIVE AUDIO"
                                            } else {
                                                span { class: "w-1.5 h-1.5 rounded-full bg-white animate-pulse" }
                                                "LIVE"
                                            }
                                        }
                                        if has_active_stories {
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-0.5 rounded-full bg-gradient-to-r from-amber-500 via-rose-500 to-violet-500 text-white text-[10px] font-bold uppercase tracking-wide shadow ring-2 ring-background cursor-pointer",
                                                title: "View active 24h stories",
                                                onclick: move |_| on_open_stories.call(None),
                                                "Story"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else if has_active_stories {
                        // State 2: Active 24h StoryRing wrapping hero avatar (zero extra height)
                        div { class: "relative",
                            button {
                                r#type: "button",
                                class: "block rounded-full cursor-pointer focus:outline-hidden focus-visible:ring-2 focus-visible:ring-primary",
                                title: "View active 24h stories",
                                aria_label: "View active stories",
                                onclick: move |_| on_open_stories.call(None),
                                StoryRing {
                                    segments: story_segments,
                                    gradient_id: format!(
                                        "profile-hero-story-{}",
                                        &pubkey_hex[..pubkey_hex.len().min(10)]
                                    ),
                                    size: 120,
                                    stroke_width: 3.5,
                                    container_class: Some(
                                        "w-[104px] h-[104px] sm:w-[120px] sm:h-[120px] rounded-full bg-background p-[5px]"
                                            .to_string(),
                                    ),
                                    div { class: "w-full h-full rounded-full overflow-hidden ring-2 ring-background bg-card",
                                        {avatar_inner}
                                    }
                                }
                            }
                            if has_close_friends_story {
                                span {
                                    class: "absolute top-1 right-1 w-6 h-6 rounded-full bg-emerald-500 text-white ring-2 ring-background flex items-center justify-center shadow pointer-events-none",
                                    title: "Includes Close Friends story",
                                    StarFilledIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                            if is_own_profile {
                                Link {
                                    to: Route::StoryNew {},
                                    class: "absolute bottom-0.5 right-0.5 w-7 h-7 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 text-white ring-2 ring-background shadow flex items-center justify-center hover:scale-105 transition",
                                    title: "Add 24h story",
                                    aria_label: "Add story",
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    } else {
                        // State 3: Standard crisp avatar (click zooms in Lightbox)
                        div { class: "relative",
                            button {
                                r#type: "button",
                                class: if avatar_url.is_some() {
                                    "block w-24 h-24 sm:w-28 sm:h-28 rounded-full ring-4 ring-background bg-card overflow-hidden shadow-sm cursor-zoom-in"
                                } else {
                                    "block w-24 h-24 sm:w-28 sm:h-28 rounded-full ring-4 ring-background bg-card overflow-hidden shadow-sm cursor-default"
                                },
                                aria_label: "View profile photo",
                                onclick: move |_| {
                                    if let Some(url) = avatar_for_zoom.clone() {
                                        open_lightbox(
                                            vec![LightboxImage::simple(
                                                url,
                                                Some("Profile photo".to_string()),
                                            )],
                                            0,
                                        );
                                    }
                                },
                                {avatar_inner}
                            }
                            if is_own_profile {
                                Link {
                                    to: Route::StoryNew {},
                                    class: "absolute bottom-0.5 right-0.5 w-7 h-7 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 text-white ring-2 ring-background shadow flex items-center justify-center hover:scale-105 transition",
                                    title: "Add 24h story",
                                    aria_label: "Add story",
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }

                // Action Cluster aligned beside lower half of avatar
                div { class: "flex flex-wrap items-center justify-end gap-1.5 sm:gap-2 pb-1",
                    button {
                        r#type: "button",
                        class: "p-2 rounded-full border border-border bg-card/80 hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                        aria_label: "Profile QR and info",
                        title: "QR & Profile Info",
                        onclick: move |_| show_info_dialog.set(true),
                        QrCodeIcon { class: "w-4.5 h-4.5".to_string() }
                    }
                    if is_own_profile {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full border border-border bg-card hover:bg-accent text-sm font-semibold transition cursor-pointer",
                            onclick: move |_| show_profile_modal.set(true),
                            EditIcon { class: "w-4 h-4".to_string() }
                            span { "Edit Profile" }
                        }
                    } else if is_authenticated {
                        if is_blocked {
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-full border border-destructive/40 bg-destructive/10 text-destructive hover:bg-destructive/20 text-sm font-semibold transition disabled:opacity-50 cursor-pointer",
                                disabled: *unblocking.read(),
                                onclick: move |_| {
                                    let pk = pk_for_unblock.clone();
                                    unblocking.set(true);
                                    spawn(async move {
                                        let _ = nostr_client::unblock_user(pk).await;
                                        unblocking.set(false);
                                    });
                                },
                                if *unblocking.read() { "Unblocking…" } else { "Unblock" }
                            }
                        } else {
                            if has_zap_target {
                                button {
                                    r#type: "button",
                                    class: "p-2 rounded-full border border-amber-500/35 bg-amber-500/10 text-amber-600 dark:text-amber-400 hover:bg-amber-500/20 transition cursor-pointer",
                                    aria_label: "Zap user",
                                    title: "Send Zap",
                                    onclick: move |_| {
                                        zap_initial_asset.set(None);
                                        show_zap_modal.set(true);
                                    },
                                    ZapIcon { class: "w-4.5 h-4.5".to_string() }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "p-2 rounded-full border border-border bg-card/80 hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                aria_label: "Send private message",
                                title: "Message",
                                onclick: move |_| show_dm_dialog.set(true),
                                MailIcon { class: "w-4.5 h-4.5".to_string() }
                            }
                            button {
                                r#type: "button",
                                class: "p-2 rounded-full border border-border bg-card/80 hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                aria_label: "Add to people list",
                                title: "Add to List",
                                onclick: move |_| show_add_to_list_modal.set(true),
                                ListIcon { class: "w-4.5 h-4.5".to_string() }
                            }
                            button {
                                r#type: "button",
                                class: if *follow_action.is_following.read() {
                                    if *follow_hover.read() {
                                        "px-4 sm:px-5 py-2 rounded-full border border-destructive/50 bg-destructive/10 text-destructive text-sm font-semibold transition cursor-pointer"
                                    } else {
                                        "px-4 sm:px-5 py-2 rounded-full border border-border bg-card hover:bg-accent text-sm font-semibold transition cursor-pointer"
                                    }
                                } else {
                                    "px-4 sm:px-5 py-2 rounded-full bg-foreground text-background hover:opacity-90 text-sm font-semibold transition cursor-pointer"
                                },
                                disabled: follow_action.disabled(),
                                onmouseenter: move |_| follow_hover.set(true),
                                onmouseleave: move |_| follow_hover.set(false),
                                onclick: move |_| follow_action.toggle.call(()),
                                if *follow_action.is_updating.read() || *follow_action.is_loading.read() {
                                    "…"
                                } else if *follow_action.is_following.read() {
                                    if *follow_hover.read() { "Unfollow" } else { "Following" }
                                } else {
                                    "Follow"
                                }
                            }
                        }
                    }
                }
            }

            // Active Live Stream banner card
            if let Some(ref live_info) = active_live {
                div { class: "mb-3",
                    Link {
                        to: Route::AddressViewer {
                            address: live_info.naddr.clone(),
                        },
                        class: "flex items-center justify-between gap-3 px-3.5 py-2.5 rounded-xl bg-red-600/10 hover:bg-red-600/15 border border-red-500/35 transition",
                        div { class: "flex items-center gap-2.5 min-w-0",
                            span { class: "w-2.5 h-2.5 rounded-full bg-red-500 animate-pulse shrink-0" }
                            div { class: "min-w-0",
                                div { class: "text-xs font-bold text-red-500 uppercase",
                                    "Live Now"
                                    if let Some(viewers) = live_info.current_participants {
                                        " · {viewers} watching"
                                    }
                                }
                                if let Some(ref t) = live_info.title {
                                    div { class: "text-sm font-semibold truncate text-foreground", "{t}" }
                                }
                            }
                        }
                        span { class: "shrink-0 px-3 py-1 rounded-full bg-red-600 text-white text-xs font-bold",
                            "Watch →"
                        }
                    }
                }
            }

            // Follow-authored NIP-56 report warning banner
            if !follow_reports.is_empty() {
                button {
                    r#type: "button",
                    class: "w-full mb-3 px-3.5 py-2.5 rounded-xl border border-amber-500/35 bg-amber-500/10 hover:bg-amber-500/15 text-left flex items-center justify-between gap-2 transition cursor-pointer",
                    onclick: move |_| show_trust_sheet.set(true),
                    div { class: "flex items-center gap-2 text-xs font-medium text-amber-800 dark:text-amber-200 min-w-0",
                        AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                        span { class: "truncate",
                            "Reported by {follow_reports.len()} person(s) you follow"
                        }
                    }
                    span { class: "text-xs font-semibold text-amber-700 dark:text-amber-300 shrink-0",
                        "Details →"
                    }
                }
            }

            // Name, Pronouns, Bot, Follows You
            {
                let is_bot_account = meta_opt.as_ref().is_some_and(|m| {
                    m.custom
                        .get("bot")
                        .and_then(|v| {
                            v.as_bool().or_else(|| {
                                v.as_str().map(|s| {
                                    matches!(s.to_lowercase().as_str(), "true" | "1" | "yes")
                                })
                            })
                        })
                        .unwrap_or(false)
                });
                let pronouns = meta_opt.as_ref().and_then(|m| {
                    m.custom
                        .get("pronouns")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty() && s.len() <= 32)
                });
                rsx! {
                    div { class: "flex flex-wrap items-center gap-2",
                        h1 { class: "nb-font-editorial text-2xl font-bold tracking-tight text-foreground break-words",
                            "{display_name}"
                        }
                        if let Some(ref p) = pronouns {
                            span { class: "px-2 py-0.5 rounded-full text-xs font-medium bg-muted text-muted-foreground",
                                "{p}"
                            }
                        }
                        if is_bot_account {
                            span {
                                class: "inline-flex items-center gap-1 px-2 py-0.5 text-xs font-medium bg-muted text-muted-foreground rounded-full",
                                title: "This account is automated",
                                CpuIcon { class: "w-3 h-3".to_string() }
                                span { "Bot" }
                            }
                        }
                        if *follows_you.read() && !is_own_profile && is_authenticated {
                            span { class: "px-2 py-0.5 rounded-full text-xs font-medium bg-primary/10 text-primary",
                                "Follows you"
                            }
                        }
                    }
                }
            }

            // Visible NIP-05 beside checkmark + @handle + copyable npub + last active
            div { class: "mt-1 flex flex-wrap items-center gap-x-2.5 gap-y-1 text-sm text-muted-foreground",
                if let Some(nip05_str) = meta_opt
                    .as_ref()
                    .and_then(|m| m.nip05.as_ref())
                    .filter(|s| !s.trim().is_empty())
                {
                    Nip05Badge {
                        pubkey: pubkey_hex.clone(),
                        nip05: nip05_str.clone(),
                        show_address: true,
                    }
                }
                if username != display_name && username != short_npub {
                    span { class: "truncate", "@{username}" }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted/70 hover:bg-accent text-xs font-mono text-muted-foreground hover:text-foreground transition cursor-pointer",
                    title: "Copy npub",
                    onclick: move |_| {
                        let val = npub_for_copy_pill.clone();
                        spawn(async move {
                            if crate::platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                copied_npub.set(true);
                                toast.success(
                                    "Copied npub".to_string(),
                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                );
                                crate::platform::timer::sleep(Duration::from_millis(1600)).await;
                                copied_npub.set(false);
                            }
                        });
                    },
                    span { "{short_npub}" }
                    if *copied_npub.read() {
                        CheckIcon { class: "w-3 h-3 text-emerald-500".to_string() }
                    } else {
                        CopyIcon { class: "w-3 h-3".to_string() }
                    }
                }
                if let Some(active_ts) = last_active_at {
                    span { class: "text-xs text-muted-foreground",
                        "Active {format_relative_time_or(active_ts.as_secs(), \"just now\")}"
                    }
                }
            }

            // WoT Trust Badge + Mutual Follower Avatar Stack
            div { class: "mt-2.5 flex flex-wrap items-center gap-2 empty:hidden",
                ProfileTrustBadge {
                    pubkey_hex: pubkey_hex.clone(),
                    is_own_profile,
                    on_open_sheet: move |_| show_trust_sheet.set(true),
                }
                if mutual_total > 0 && !mutual_sample.is_empty() {
                    {
                        let names: Vec<String> = mutual_sample
                            .iter()
                            .take(2)
                            .map(|pk| {
                                profiles::get_profile_tracked(pk)
                                    .as_ref()
                                    .and_then(profiles::display_name_or_name)
                                    .unwrap_or_else(|| format_npub_short(pk))
                            })
                            .collect();
                        let summary_text = match (names.as_slice(), mutual_total) {
                            ([a], 1) => format!("Followed by {a}"),
                            ([a, b], 2) => format!("Followed by {a} and {b}"),
                            ([a, b], n) => format!(
                                "Followed by {a}, {b}, and {} other{}",
                                n - 2,
                                if n - 2 == 1 { "" } else { "s" }
                            ),
                            ([a], n) => format!("Followed by {a} and {} others", n - 1),
                            _ => format!("Followed by {mutual_total} people you follow"),
                        };
                        rsx! {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-2 text-xs text-muted-foreground hover:text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    followers_modal_tab.set(FollowersTab::Followers);
                                    followers_modal_wot_only.set(true);
                                    show_followers_modal.set(true);
                                },
                                div { class: "flex -space-x-1.5 shrink-0",
                                    for pk in mutual_sample.iter().take(3) {
                                        {
                                            let prof = profiles::get_profile_tracked(pk);
                                            let pic = prof
                                                .as_ref()
                                                .and_then(|p| p.picture.clone())
                                                .filter(|u| is_valid_http_url(u));
                                            let initial = prof
                                                .as_ref()
                                                .and_then(profiles::display_name_or_name)
                                                .and_then(|n| n.chars().next())
                                                .unwrap_or('?')
                                                .to_uppercase()
                                                .to_string();
                                            rsx! {
                                                if let Some(url) = pic {
                                                    img {
                                                        key: "mf-{pk}",
                                                        src: "{url}",
                                                        alt: "Mutual follower",
                                                        class: "w-5 h-5 rounded-full object-cover ring-2 ring-background",
                                                    }
                                                } else {
                                                    div {
                                                        key: "mf-{pk}",
                                                        class: "w-5 h-5 rounded-full bg-muted ring-2 ring-background flex items-center justify-center text-[9px] font-semibold text-muted-foreground",
                                                        "{initial}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                span { class: "hover:underline", "{summary_text}" }
                            }
                        }
                    }
                }
            }

            // Bio with NIP-30 custom emoji support
            if let Some(about) = meta_opt
                .as_ref()
                .and_then(|m| m.about.as_ref())
                .filter(|a| !a.trim().is_empty())
            {
                p { class: "whitespace-pre-wrap break-words mt-3 text-sm sm:text-[15px] leading-relaxed text-foreground/95",
                    {render_bio_content(about, &emojis_map)}
                }
            }

            // NIP-38 General User Status pill (+ owner Set/Edit modal)
            ProfileGeneralStatusSection {
                pubkey_hex: pubkey_hex.clone(),
                is_own_profile,
                is_authenticated,
            }

            // Metadata chips (Website + Birthday — pure SVG icons, zero emojis)
            if let Some(ref metadata) = meta_opt {
                {
                    let website_href = metadata
                        .website
                        .as_deref()
                        .and_then(|w| crate::utils::validation::safe_external_href(w).map(|h| (h, strip_https(w))));
                    let birthday_str = metadata.custom.get("birthday").and_then(|v| {
                        if !v.is_object() {
                            return None;
                        }
                        let months = [
                            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct",
                            "Nov", "Dec",
                        ];
                        let month = v.get("month").and_then(|m| m.as_u64()).map(|m| m as usize);
                        let day = v.get("day").and_then(|d| d.as_u64());
                        let year = v.get("year").and_then(|y| y.as_u64());
                        match (month, day, year) {
                            (Some(m), Some(d), Some(y)) if (1..=12).contains(&m) => {
                                Some(format!("{} {}, {}", months[m - 1], d, y))
                            }
                            (Some(m), Some(d), None) if (1..=12).contains(&m) => {
                                Some(format!("{} {}", months[m - 1], d))
                            }
                            (Some(m), None, None) if (1..=12).contains(&m) => {
                                Some(months[m - 1].to_string())
                            }
                            _ => None,
                        }
                    });
                    if website_href.is_some() || birthday_str.is_some() {
                        rsx! {
                            div { class: "flex flex-wrap items-center gap-x-4 gap-y-1.5 mt-3 text-xs sm:text-sm text-muted-foreground",
                                if let Some((href, label)) = website_href {
                                    a {
                                        href: "{href}",
                                        target: "_blank",
                                        rel: "noopener noreferrer",
                                        class: "inline-flex items-center gap-1.5 text-primary hover:underline max-w-full",
                                        LinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        span { class: "truncate", "{label}" }
                                    }
                                }
                                if let Some(bday) = birthday_str {
                                    span { class: "inline-flex items-center gap-1.5",
                                        CalendarIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        span { "Born {bday}" }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                PayToChips {
                    pubkey: pubkey_hex.clone(),
                    lud16: metadata.lud16.clone(),
                    bch_address: metadata
                        .custom
                        .get("bch_address")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .or_else(|| {
                            profiles::get_cached_profile(&pubkey_hex)
                                .and_then(|p| p.bch_address)
                        }),
                    on_zap: move |_| {
                        zap_initial_asset.set(None);
                        show_zap_modal.set(true);
                    },
                    on_zap_bch: move |_| {
                        zap_initial_asset.set(Some(
                            crate::services::payments::asset::PaymentAsset::BchSats,
                        ));
                        show_zap_modal.set(true);
                    },
                }
                {
                    #[cfg(any(
                        feature = "cashu",
                        feature = "scruple",
                        feature = "bch",
                        feature = "spark"
                    ))]
                    {
                        rsx! {
                            ProfileClinkOfferChip {
                                pubkey_hex: pubkey_hex.clone(),
                                kind0_offer: metadata
                                    .custom
                                    .get("clink_offer")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string)
                                    .or_else(|| {
                                        profiles::get_cached_profile(&pubkey_hex)
                                            .and_then(|p| p.clink_offer)
                                    }),
                                nip05: metadata.nip05.clone(),
                            }
                        }
                    }
                    #[cfg(not(any(
                        feature = "cashu",
                        feature = "scruple",
                        feature = "bch",
                        feature = "spark"
                    )))]
                    {
                        rsx! {}
                    }
                }
            }

            // Following & Followers counters
            div { class: "flex flex-wrap items-center gap-4 mt-3 text-sm",
                button {
                    r#type: "button",
                    class: "hover:underline cursor-pointer",
                    onclick: move |_| {
                        followers_modal_tab.set(FollowersTab::Following);
                        followers_modal_wot_only.set(false);
                        show_followers_modal.set(true);
                    },
                    span { class: "font-bold text-foreground", "{following_count.read()}" }
                    span { class: "text-muted-foreground ml-1", "Following" }
                }
                button {
                    r#type: "button",
                    class: "hover:underline cursor-pointer",
                    onclick: move |_| {
                        followers_modal_tab.set(FollowersTab::Followers);
                        followers_modal_wot_only.set(false);
                        show_followers_modal.set(true);
                    },
                    span { class: "font-bold text-foreground", "{effective_followers}" }
                    span { class: "text-muted-foreground ml-1", "Followers" }
                }
            }

            // Dynamic cross-hub pills (Code Profile / Wiki)
            if *has_code_events.read() || *has_wiki_events.read() {
                {
                    let switch_pubkey = profile_route_id(&pubkey_hex);
                    rsx! {
                        div { class: "flex flex-wrap items-center gap-2 mt-3",
                            if *has_code_events.read() {
                                {
                                    #[cfg(feature = "code_hosting")]
                                    {
                                        rsx! {
                                            Link {
                                                to: Route::CodeUserProfile {
                                                    pubkey: switch_pubkey.clone(),
                                                },
                                                class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium bg-muted hover:bg-accent border border-border text-foreground transition",
                                                CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                                                "Code Profile →"
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "code_hosting"))]
                                    {
                                        rsx! {}
                                    }
                                }
                            }
                            if *has_wiki_events.read() {
                                Link {
                                    to: Route::WikiAuthor {
                                        pubkey: switch_pubkey,
                                    },
                                    class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium bg-muted hover:bg-accent border border-border text-foreground transition",
                                    BookOpenIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Wiki →"
                                }
                            }
                        }
                    }
                }
            }
        }

        ProfileBadgesSection { pubkey: pubkey_hex.clone() }
        ProfileAttestationsSection { pubkey_hex: pubkey_hex.clone() }
        ExternalIdentitiesSection { pubkey: pubkey_hex }
    }
}

#[component]
fn ProfileActionsMenu(
    pubkey_hex: String,
    npub: String,
    avatar_url: Option<String>,
    is_own_profile: bool,
    is_authenticated: bool,
    is_blocked: bool,
    on_show_info: EventHandler<()>,
    on_refresh: EventHandler<()>,
    on_report: EventHandler<()>,
) -> Element {
    let mut is_open = use_signal(|| false);
    let mut show_recommend = use_signal(|| false);
    let nav = use_navigator();
    let toast = consume_toast();
    let has_signer = *nostr_client::HAS_SIGNER.read();

    let nprofile = profile_route_id(&pubkey_hex);
    let profile_link = format!("{}/{}", get_canonical_external_origin(), nprofile);
    let npub_for_copy = npub.clone();
    let npub_for_search = npub.clone();
    let nprofile_for_copy = nprofile.clone();
    let author_for_nav = pubkey_hex.clone();
    let pk_for_block = pubkey_hex.clone();
    let avatar_for_view = avatar_url.clone();

    rsx! {
        div { class: "relative",
            crate::components::ActionMenuTrigger {
                label: "Profile actions".to_string(),
                is_open,
                class: Some("p-2 hover:bg-accent rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer".to_string()),
            }
            if *is_open.read() {
                crate::components::ActionMenuPanel {
                    label: "Profile actions".to_string(),
                    is_open,
                    class: Some("absolute right-0 mt-2 w-60 bg-card border border-border rounded-xl shadow-xl z-50 py-1.5".to_string()),
                    if avatar_for_view.is_some() {
                        button {
                            r#type: "button",
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            role: "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                is_open.set(false);
                                if let Some(url) = avatar_for_view.clone() {
                                    open_lightbox(
                                        vec![LightboxImage::simple(url, Some("Profile photo".to_string()))],
                                        0,
                                    );
                                }
                            },
                            ExternalLinkIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            span { class: "text-sm", "View profile photo" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        role: "menuitem",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            let val = npub_for_copy.clone();
                            spawn(async move {
                                if crate::platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                    toast.success("Copied npub".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                }
                            });
                        },
                        CopyIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        span { class: "text-sm", "Copy npub" }
                    }
                    button {
                        r#type: "button",
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        role: "menuitem",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            let val = nprofile_for_copy.clone();
                            spawn(async move {
                                if crate::platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                    toast.success("Copied nprofile".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                }
                            });
                        },
                        CopyIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        span { class: "text-sm", "Copy nprofile" }
                    }
                    button {
                        r#type: "button",
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        role: "menuitem",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            let val = profile_link.clone();
                            spawn(async move {
                                if crate::platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                    toast.success("Copied profile link".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                }
                            });
                        },
                        Link2Icon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        span { class: "text-sm", "Copy profile link" }
                    }
                    button {
                        r#type: "button",
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        role: "menuitem",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            on_show_info.call(());
                        },
                        QrCodeIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        span { class: "text-sm", "Show QR & info" }
                    }
                    button {
                        r#type: "button",
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        role: "menuitem",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            nav.push(Route::Search {
                                q: format!("from:{npub_for_search} "),
                            });
                        },
                        SearchIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        span { class: "text-sm", "Search posts" }
                    }
                    button {
                        r#type: "button",
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        role: "menuitem",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            on_refresh.call(());
                        },
                        RefreshIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        span { class: "text-sm", "Refresh profile & relays" }
                    }
                    div { class: "my-1 border-t border-border/70" }
                    if has_signer && !is_own_profile {
                        button {
                            r#type: "button",
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            role: "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_recommend.set(true);
                                is_open.set(false);
                            },
                            ShieldIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            span { class: "text-sm", "Recommend as Attestor…" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        role: "menuitem",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            is_open.set(false);
                            nav.push(Route::Attestations {
                                author: Some(author_for_nav.clone()),
                            });
                        },
                        ShieldIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        span { class: "text-sm", "View Attestations" }
                    }
                    if is_authenticated && has_signer && !is_own_profile {
                        div { class: "my-1 border-t border-border/70" }
                        button {
                            r#type: "button",
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            role: "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                is_open.set(false);
                                let pk = pk_for_block.clone();
                                spawn(async move {
                                    let res = if is_blocked {
                                        nostr_client::unblock_user(pk).await
                                    } else {
                                        nostr_client::block_user(pk).await
                                    };
                                    match res {
                                        Ok(_) => toast.success(
                                            if is_blocked { "Unblocked user" } else { "Blocked user" }.to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        ),
                                        Err(err) => toast.error(
                                            format!("Action failed: {err}"),
                                            ToastOptions::new().duration(Duration::from_secs(3)),
                                        ),
                                    }
                                });
                            },
                            XCircleIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            span { class: "text-sm",
                                if is_blocked { "Unblock user" } else { "Block user" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 text-left text-sm text-destructive hover:bg-destructive/10 flex items-center gap-2.5 transition cursor-pointer",
                            role: "menuitem",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                is_open.set(false);
                                on_report.call(());
                            },
                            FlagIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Report user…" }
                        }
                    }
                }
            }
            if *show_recommend.read() {
                crate::components::attestations::RecommendAttestorModal {
                    target_pubkey_hex: pubkey_hex.clone(),
                    on_close: move |_| show_recommend.set(false),
                }
            }
        }
    }
}

#[cfg(any(
    feature = "cashu",
    feature = "scruple",
    feature = "bch",
    feature = "spark"
))]
#[component]
fn ProfileClinkOfferChip(
    pubkey_hex: String,
    kind0_offer: Option<String>,
    nip05: Option<String>,
) -> Element {
    let mut resolved_offer = use_signal(|| kind0_offer.clone());
    let mut sheet_open = use_signal(|| false);
    let guard = crate::hooks::use_stale_guard::use_stale_guard();

    let key = (pubkey_hex.clone(), kind0_offer.clone(), nip05.clone());
    use_effect(use_reactive(&key, move |(pk, k0, n05)| {
        let stamp = guard.bump();
        if let Some(raw) = k0
            && nostrblue_protocol::clink::ClinkPointerParser::parse_offer(&raw).is_some()
        {
            resolved_offer.set(Some(raw));
            return;
        }
        resolved_offer.set(None);
        if n05.as_deref().is_none_or(|s| s.trim().is_empty()) {
            return;
        }
        spawn(async move {
            let found = crate::stores::clink_store::resolve_profile_clink_offer(
                &pk,
                n05.as_deref(),
                false,
            )
            .await
            .and_then(|o| o.encode().ok());
            if !guard.is_stale(stamp) {
                resolved_offer.set(found);
            }
        });
    }));

    let Some(offer_bech32) = resolved_offer.read().clone() else {
        return rsx! {};
    };

    rsx! {
        div { class: "mt-2 flex items-center gap-2",
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full border border-orange-500/35 bg-orange-500/10 hover:bg-orange-500/20 text-xs font-semibold text-orange-700 dark:text-orange-300 transition cursor-pointer",
                onclick: move |_| sheet_open.set(true),
                crate::components::icons::BoltIcon { class: "w-3.5 h-3.5".to_string() }
                "Pay CLINK Offer"
            }
            if *sheet_open.read() {
                crate::routes::wallets_split::ClinkOfferPaySheetLazy {
                    open: sheet_open,
                    offer_bech32,
                    recipient_pubkey: Some(pubkey_hex),
                    on_close: move |_| sheet_open.set(false),
                }
            }
        }
    }
}

#[component]
fn ProfileAttestationsSection(pubkey_hex: String) -> Element {
    let mut proficiencies = use_signal(Vec::<u16>::new);
    let guard = crate::hooks::use_stale_guard::use_stale_guard();

    let pk_for_effect = pubkey_hex.clone();
    use_effect(use_reactive(&pk_for_effect, move |pk| {
        let stamp = guard.bump();
        proficiencies.set(Vec::new());
        spawn(async move {
            if let Ok(kinds) =
                crate::stores::social::attestation_store::fetch_proficiencies_for_pubkey(&pk).await
            {
                if guard.is_stale(stamp) {
                    return;
                }
                proficiencies.set(kinds);
            }
        });
    }));

    let kinds = proficiencies.read().clone();
    if kinds.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "px-4 pb-2.5 flex flex-wrap items-center gap-2",
            span { class: "inline-flex items-center gap-1 text-xs font-medium text-muted-foreground",
                ShieldIcon { class: "w-3.5 h-3.5 text-sky-500".to_string() }
                span { "Attestor:" }
            }
            for k in kinds {
                span {
                    key: "prof-{k}",
                    class: "px-2 py-0.5 text-xs rounded-full bg-sky-500/12 text-sky-700 dark:text-sky-300 border border-sky-500/25 font-medium",
                    "Kind {k} ({crate::utils::route_for_kind::content_label_for_kind(k)})"
                }
            }
            Link {
                to: Route::Attestations {
                    author: Some(pubkey_hex),
                },
                class: "text-xs text-primary hover:underline",
                "Attestations issued →"
            }
        }
    }
}

const STATUS_EXPIRY_OPTIONS: &[(&str, Option<u64>)] = &[
    ("Never", None),
    ("1h", Some(3_600)),
    ("4h", Some(14_400)),
    ("24h", Some(86_400)),
    ("7d", Some(604_800)),
];

#[component]
fn ProfileGeneralStatusSection(
    pubkey_hex: String,
    is_own_profile: bool,
    is_authenticated: bool,
) -> Element {
    let mut show_status_modal = use_signal(|| false);
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let can_edit = is_own_profile && is_authenticated && has_signer;
    let status_guard = crate::hooks::use_stale_guard::use_stale_guard();

    let pk_for_effect = pubkey_hex.clone();
    use_effect(use_reactive(&pk_for_effect, move |pk| {
        let stamp = status_guard.bump();
        spawn(async move {
            let _ = nostrblue_core::stores::social::user_status_store::fetch_general_status(&pk)
                .await;
            let _ = status_guard.is_stale(stamp);
        });
    }));

    let active_status =
        nostrblue_core::stores::social::user_status_store::get_general_status_tracked(&pubkey_hex);

    if active_status.is_none() && !can_edit {
        return rsx! {};
    }

    rsx! {
        div { class: "mt-2.5 flex flex-wrap items-center gap-2",
            if let Some(ref status) = active_status {
                {
                    let valid_href = status.url.as_deref().and_then(
                        nostrblue_core::stores::social::user_status_store::validate_status_https_url,
                    );
                    rsx! {
                        div { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-muted/70 border border-border/70 text-xs text-foreground max-w-full",
                            span { class: "w-2 h-2 rounded-full bg-emerald-500 shrink-0" }
                            if let Some(ref href) = valid_href {
                                a {
                                    href: "{href}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "inline-flex items-center gap-1 min-w-0 hover:text-primary transition",
                                    span { class: "break-words", "{status.content}" }
                                    ExternalLinkIcon { class: "w-3 h-3 text-muted-foreground shrink-0".to_string() }
                                }
                            } else {
                                span { class: "break-words", "{status.content}" }
                            }
                            if can_edit {
                                button {
                                    r#type: "button",
                                    class: "ml-1 p-0.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                                    title: "Edit status",
                                    aria_label: "Edit status",
                                    onclick: move |_| show_status_modal.set(true),
                                    EditIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                        }
                    }
                }
            } else if can_edit {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-dashed border-border hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                    onclick: move |_| show_status_modal.set(true),
                    SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                    span { "Set status" }
                }
            }
        }
        if *show_status_modal.read() {
            UserStatusModal {
                open: show_status_modal,
                current_status: active_status,
                on_close: move |_| show_status_modal.set(false),
            }
        }
    }
}

#[component]
fn UserStatusModal(
    open: Signal<bool>,
    current_status: Option<nostrblue_core::stores::social::user_status_store::UserGeneralStatus>,
    on_close: EventHandler<()>,
) -> Element {
    let has_existing = current_status.is_some();
    let initial_text = current_status
        .as_ref()
        .map(|s| s.content.clone())
        .unwrap_or_default();
    let initial_url = current_status
        .as_ref()
        .and_then(|s| s.url.clone())
        .unwrap_or_default();
    let mut status_text = use_signal(move || initial_text);
    let mut status_url = use_signal(move || initial_url);
    let mut expiration_secs = use_signal(|| Option::<u64>::None);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let toast = consume_toast();

    let handle_save = move |_| {
        if *saving.peek() {
            return;
        }
        let text = status_text.peek().trim().to_string();
        if text.is_empty() {
            error.set(Some("Enter a status message or click Clear status.".to_string()));
            return;
        }
        let raw_url = status_url.peek().trim().to_string();
        let opt_url = if raw_url.is_empty() {
            None
        } else {
            match nostrblue_core::stores::social::user_status_store::validate_status_https_url(
                &raw_url,
            ) {
                Some(valid) => Some(valid),
                None => {
                    error.set(Some("Optional link must be a valid https:// URL.".to_string()));
                    return;
                }
            }
        };
        let exp = *expiration_secs.peek();
        saving.set(true);
        error.set(None);
        spawn(async move {
            match nostrblue_core::stores::social::user_status_store::publish_general_status(
                text, opt_url, exp,
            )
            .await
            {
                Ok(_) => {
                    saving.set(false);
                    toast.success(
                        "Status updated".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                    on_close.call(());
                }
                Err(err) => {
                    error.set(Some(err));
                    saving.set(false);
                }
            }
        });
    };

    let handle_clear = move |_| {
        if *saving.peek() {
            return;
        }
        saving.set(true);
        error.set(None);
        spawn(async move {
            match nostrblue_core::stores::social::user_status_store::clear_general_status().await {
                Ok(()) => {
                    saving.set(false);
                    toast.success(
                        "Status cleared".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                    on_close.call(());
                }
                Err(err) => {
                    error.set(Some(err));
                    saving.set(false);
                }
            }
        });
    };

    let is_saving = *saving.read();
    let selected_exp = *expiration_secs.read();
    let text_empty = status_text.read().trim().is_empty();

    rsx! {
        Modal {
            open,
            title: Some("Set Status".to_string()),
            size: Some(ModalSize::Md),
            on_close: move |_| {
                if !*saving.peek() {
                    on_close.call(());
                }
            },
            div { class: "p-4 sm:p-5 space-y-4",
                p { class: "text-xs text-muted-foreground",
                    "Share a short NIP-38 status (kind 30315) on your profile."
                }
                div { class: "space-y-1.5",
                    label { class: "block text-xs font-medium text-foreground",
                        "Status"
                    }
                    input {
                        r#type: "text",
                        maxlength: "160",
                        class: "w-full px-3 py-2 rounded-xl bg-background border border-border text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        placeholder: "What are you working on or up to?",
                        value: "{status_text}",
                        oninput: move |evt| {
                            status_text.set(evt.value());
                            error.set(None);
                        },
                    }
                }
                div { class: "space-y-1.5",
                    label { class: "block text-xs font-medium text-foreground",
                        "Link (optional)"
                    }
                    input {
                        r#type: "url",
                        class: "w-full px-3 py-2 rounded-xl bg-background border border-border text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        placeholder: "https://example.com",
                        value: "{status_url}",
                        oninput: move |evt| {
                            status_url.set(evt.value());
                            error.set(None);
                        },
                    }
                }
                div { class: "space-y-1.5",
                    div { class: "flex items-center gap-1.5 text-xs font-medium text-foreground",
                        ClockIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        span { "Expires after" }
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        for (label, secs) in STATUS_EXPIRY_OPTIONS.iter().copied() {
                            button {
                                key: "exp-{label}",
                                r#type: "button",
                                disabled: is_saving,
                                class: if selected_exp == secs {
                                    "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold transition cursor-pointer"
                                } else {
                                    "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| expiration_secs.set(secs),
                                "{label}"
                            }
                        }
                    }
                }
                if let Some(ref err) = *error.read() {
                    div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{err}" }
                    }
                }
                div { class: "flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-border",
                    if has_existing {
                        button {
                            r#type: "button",
                            disabled: is_saving,
                            class: "px-3 py-2 rounded-lg border border-destructive/30 text-destructive hover:bg-destructive/10 text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                            onclick: handle_clear,
                            "Clear status"
                        }
                    } else {
                        div {}
                    }
                    div { class: "flex items-center gap-2",
                        button {
                            r#type: "button",
                            disabled: is_saving,
                            class: "px-3.5 py-2 rounded-lg border border-border hover:bg-accent text-xs font-medium text-foreground transition disabled:opacity-50 cursor-pointer",
                            onclick: move |_| on_close.call(()),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            disabled: is_saving || text_empty,
                            class: "px-4 py-2 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                            onclick: handle_save,
                            if is_saving { "Saving…" } else { "Save status" }
                        }
                    }
                }
            }
        }
    }
}
