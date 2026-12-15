use crate::components::icons::{InfoIcon, ListIcon, MailIcon};
use crate::components::viewers::profile::cards::render_bio_content;
use crate::components::viewers::profile::types::{
    get_avatar_initial, get_display_name, get_username, strip_https,
};
use crate::components::viewers::profile::ProfileTab;
use crate::components::{
    ExternalIdentitiesSection, FollowersTab, Nip05Badge, PayToChips, ProfileBadgesSection,
};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;

#[component]
#[allow(clippy::too_many_arguments)]
pub(crate) fn ProfileHeader(
    pubkey: String,
    is_own_profile: bool,
    is_authenticated: bool,
    profile_data: Signal<Option<nostr::nips::nip01::Metadata>>,
    metadata_error: Signal<Option<String>>,
    mut retry_count: Signal<u32>,
    active_tab: Signal<ProfileTab>,
    post_count: Signal<usize>,
    mut is_following: Signal<bool>,
    mut follow_loading: Signal<bool>,
    follows_you: Signal<bool>,
    following_count: Signal<usize>,
    followers_count: Signal<usize>,
    mut show_profile_modal: Signal<bool>,
    mut show_dm_dialog: Signal<bool>,
    mut show_info_dialog: Signal<bool>,
    mut show_zap_modal: Signal<bool>,
    mut show_add_to_list_modal: Signal<bool>,
    mut show_followers_modal: Signal<bool>,
    mut followers_modal_tab: Signal<FollowersTab>,
) -> Element {
    let pubkey_for_button = pubkey.clone();
    let pubkey_for_display = pubkey.clone();

    rsx! {
        div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
            div { class: "px-4 py-3 flex items-center gap-4",
                button {
                    class: "p-2 hover:bg-accent rounded-full transition",
                    onclick: move |_| {
                        let nav = navigator();
                        nav.go_back();
                    },
                    "←"
                }
                div {
                    if let Some(metadata) = profile_data.read().as_ref() {
                        h2 { class: "text-xl font-bold",
                            "{get_display_name(metadata, &pubkey_for_display)}"
                        }
                        if matches!(*active_tab.read(), ProfileTab::Posts) && *post_count.read() > 0 {
                            p { class: "text-sm text-muted-foreground",
                                "{post_count.read()} posts"
                            }
                        }
                    } else {
                        h2 { class: "text-xl font-bold",
                            {
                                if let Some(pk) = crate::utils::nips::nip19::parse_pubkey(&pubkey_for_display) {
                                    let npub = pk.to_bech32().unwrap_or_else(|_| pubkey_for_display.clone());
                                    if npub.len() > 16 {
                                        format!("{}...{}", &npub[..12], &npub[npub.len() - 4..])
                                    } else {
                                        npub
                                    }
                                } else {
                                    pubkey_for_display.clone()
                                }
                            }
                        }
                    }
                }
            }
        }
        div { class: "relative",
            if let Some(metadata) = profile_data.read().as_ref() {
                if let Some(banner) = &metadata.banner {
                    img {
                        src: "{banner}",
                        class: "w-full h-48 object-cover",
                        alt: "Profile banner",
                    }
                } else {
                    div { class: "w-full h-48 bg-gradient-to-r from-blue-500 via-purple-500 to-pink-500" }
                }
            } else {
                div { class: "w-full h-48 bg-gradient-to-r from-blue-500/20 via-purple-500/20 to-pink-500/20 animate-pulse" }
            }
            div { class: "absolute bottom-0 left-4 transform translate-y-1/2",
                if let Some(metadata) = profile_data.read().as_ref() {
                    if let Some(picture) = &metadata.picture {
                        img {
                            class: "w-32 h-32 rounded-full border-4 border-background bg-background",
                            src: "{picture}",
                            alt: "Avatar",
                        }
                    } else {
                        div { class: "w-32 h-32 rounded-full border-4 border-background bg-blue-600 flex items-center justify-center text-white text-4xl font-bold",
                            "{get_avatar_initial(metadata)}"
                        }
                    }
                } else {
                    div { class: "w-32 h-32 rounded-full border-4 border-background bg-muted animate-pulse" }
                }
            }
        }
        div { class: "px-4 pb-4",
            div { class: "flex justify-end gap-2 pt-4 mb-16",
                if metadata_error.read().is_some() {
                    button {
                        class: "p-2 border border-orange-300 rounded-full hover:bg-accent transition text-orange-500",
                        onclick: move |_| {
                            retry_count += 1;
                        },
                        "aria-label": "Retry",
                        title: "Retry loading profile",
                        svg {
                            "aria-hidden": "true",
                            class: "w-5 h-5",
                            xmlns: "http://www.w3.org/2000/svg",
                            view_box: "0 0 24 24",
                            fill: "none",
                            stroke: "currentColor",
                            stroke_width: "2",
                            stroke_linecap: "round",
                            stroke_linejoin: "round",
                            polyline { points: "23 4 23 10 17 10" }
                            path { d: "20.49 15a9 9 0 1 1-2.12-9.36L23 10" }
                        }
                    }
                }
                button {
                    class: "p-2 border border-border rounded-full hover:bg-accent transition",
                    onclick: move |_| show_info_dialog.set(true),
                    "aria-label": "Info",
                    title: "Info",
                    InfoIcon { class: "w-5 h-5".to_string(), filled: false }
                }
                if !is_own_profile && is_authenticated {
                    button {
                        class: "p-2 border border-border rounded-full hover:bg-accent transition",
                        onclick: move |_| show_dm_dialog.set(true),
                        "aria-label": "Message",
                        title: "Message",
                        MailIcon { class: "w-5 h-5".to_string(), filled: false }
                    }
                }
                if !is_own_profile && is_authenticated {
                    button {
                        class: "p-2 border border-border rounded-full hover:bg-accent transition",
                        onclick: move |_| show_add_to_list_modal.set(true),
                        "aria-label": "Add to List",
                        title: "Add to List",
                        ListIcon { class: "w-5 h-5".to_string(), filled: false }
                    }
                }
                if is_own_profile {
                    button {
                        class: "px-6 py-2 border border-border rounded-full font-semibold hover:bg-accent transition",
                        onclick: move |_| show_profile_modal.set(true),
                        "Edit Profile"
                    }
                } else if is_authenticated {
                    button {
                        class: if *is_following.read() { "px-6 py-2 border border-border rounded-full font-semibold hover:bg-accent transition" } else { "px-6 py-2 bg-foreground text-background rounded-full font-semibold hover:opacity-90 transition" },
                        disabled: *follow_loading.read(),
                        onclick: move |_| {
                            let pubkey_clone = pubkey_for_button.clone();
                            follow_loading.set(true);
                            spawn(async move {
                                let hex_pubkey = match crate::utils::nips::nip19::parse_pubkey(&pubkey_clone) {
                                    Some(pk) => pk.to_hex(),
                                    None => {
                                        follow_loading.set(false);
                                        return;
                                    }
                                };
                                let result = if *is_following.read() {
                                    nostr_client::unfollow_user(hex_pubkey).await
                                } else {
                                    nostr_client::follow_user(hex_pubkey).await
                                };
                                match result {
                                    Ok(_) => {
                                        let current = *is_following.read();
                                        is_following.set(!current);
                                    }
                                    Err(e) => {
                                        log::error!("Failed to follow/unfollow: {}", e);
                                    }
                                }
                                follow_loading.set(false);
                            });
                        },
                        if *follow_loading.read() {
                            "..."
                        } else if *is_following.read() {
                            "Following"
                        } else {
                            "Follow"
                        }
                    }
                }
            }
            if *follows_you.read() && !is_own_profile && is_authenticated {
                span { class: "inline-block px-2 py-1 bg-muted text-muted-foreground text-xs rounded mb-2",
                    "Follows you"
                }
            }
            if let Some(metadata) = profile_data.read().as_ref() {
                {
                    let is_bot_account = metadata
                        .custom
                        .get("bot")
                        .and_then(|v| {
                            if let Some(b) = v.as_bool() {
                                Some(b)
                            } else if let Some(s) = v.as_str() {
                                match s.to_lowercase().as_str() {
                                    "true" | "1" | "yes" => Some(true),
                                    _ => Some(false),
                                }
                            } else {
                                None
                            }
                        })
                        .unwrap_or(false);
                    rsx! {
                        h1 { class: "text-2xl font-bold flex items-center gap-2",
                            "{get_display_name(metadata, &pubkey_for_display)}"
                            if is_bot_account {
                                span {
                                    class: "inline-flex items-center gap-1 px-2 py-0.5 text-xs font-medium bg-gray-100 dark:bg-gray-800 text-gray-600 dark:text-gray-400 rounded-full",
                                    title: "This account is a bot",
                                    svg {
                                        "aria-hidden": "true",
                                        class: "w-3 h-3",
                                        xmlns: "http://www.w3.org/2000/svg",
                                        fill: "none",
                                        view_box: "0 0 24 24",
                                        stroke: "currentColor",
                                        stroke_width: "2",
                                        path {
                                            stroke_linecap: "round",
                                            stroke_linejoin: "round",
                                            d: "M9.75 17L9 20l-1 1h8l-1-1-.75-3M3 13h18M5 17h14a2 2 0 002-2V5a2 2 0 00-2-2H5a2 2 0 00-2 2v10a2 2 0 002 2z",
                                        }
                                    }
                                    "Bot"
                                }
                            }
                        }
                    }
                }
                p { class: "text-muted-foreground flex items-center gap-1",
                    "@{get_username(metadata, &pubkey_for_display)}"
                    if let Some(nip05_str) = &metadata.nip05 {
                        if !nip05_str.is_empty() {
                            Nip05Badge {
                                pubkey: crate::utils::nips::nip19::parse_pubkey(&pubkey_for_display)
                                    .map(|pk| pk.to_hex())
                                    .unwrap_or_else(|| pubkey_for_display.clone()),
                                nip05: nip05_str.clone(),
                            }
                        }
                    }
                }
                if let Some(about) = &metadata.about {
                    if !about.is_empty() {
                        p { class: "whitespace-pre-wrap break-words mt-3",
                            {render_bio_content(about)}
                        }
                    }
                }
                div { class: "flex flex-wrap gap-4 mt-3 text-sm text-muted-foreground",
                    if let Some(website) = &metadata.website {
                        if let Some(href) = crate::utils::validation::safe_external_href(website) {
                            a {
                                href: "{href}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "text-blue-500 hover:underline flex items-center gap-1",
                                "🔗 {strip_https(website)}"
                            }
                        }
                    }
                    {
                        let birthday_str = metadata
                            .custom
                            .get("birthday")
                            .and_then(|v| {
                                if v.is_object() {
                                    let months = [
                                        "Jan", "Feb", "Mar", "Apr", "May", "Jun",
                                        "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
                                    ];
                                    let month = v
                                        .get("month")
                                        .and_then(|m| m.as_u64())
                                        .map(|m| m as usize);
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
                                } else {
                                    None
                                }
                            });
                        if let Some(bday) = birthday_str {
                            rsx! {
                                span { class: "flex items-center gap-1", "🎂 {bday}" }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                }
                PayToChips {
                    pubkey: pubkey_for_display.clone(),
                    lud16: metadata.lud16.clone(),
                    on_zap: move |_| show_zap_modal.set(true),
                }
                div { class: "flex gap-4 mt-3",
                    div {
                        class: "hover:underline cursor-pointer",
                        onclick: move |_| {
                            followers_modal_tab.set(FollowersTab::Following);
                            show_followers_modal.set(true);
                        },
                        span { class: "font-bold", "{following_count.read()}" }
                        span { class: "text-muted-foreground ml-1", "Following" }
                    }
                    div {
                        class: "hover:underline cursor-pointer",
                        onclick: move |_| {
                            followers_modal_tab.set(FollowersTab::Followers);
                            show_followers_modal.set(true);
                        },
                        span { class: "font-bold", "{followers_count.read()}" }
                        span { class: "text-muted-foreground ml-1", "Followers" }
                    }
                }
            } else {
                h1 { class: "text-2xl font-bold",
                    {
                        if let Some(pk) = crate::utils::nips::nip19::parse_pubkey(&pubkey_for_display) {
                            let npub = pk.to_bech32().unwrap_or_else(|_| pubkey_for_display.clone());
                            if npub.len() > 16 {
                                format!("{}...{}", &npub[..12], &npub[npub.len() - 4..])
                            } else {
                                npub
                            }
                        } else {
                            pubkey_for_display.clone()
                        }
                    }
                }
                p { class: "text-muted-foreground",
                    {
                        if let Some(pk) = crate::utils::nips::nip19::parse_pubkey(&pubkey_for_display) {
                            let npub = pk.to_bech32().unwrap_or_else(|_| pubkey_for_display.clone());
                            if npub.len() > 18 {
                                format!("@{}...{}", &npub[..12], &npub[npub.len() - 6..])
                            } else {
                                format!("@{}", npub)
                            }
                        } else {
                            format!("@{}", pubkey_for_display)
                        }
                    }
                }
                div { class: "flex gap-4 mt-3",
                    div {
                        class: "hover:underline cursor-pointer",
                        onclick: move |_| {
                            followers_modal_tab.set(FollowersTab::Following);
                            show_followers_modal.set(true);
                        },
                        span { class: "font-bold", "{following_count.read()}" }
                        span { class: "text-muted-foreground ml-1", "Following" }
                    }
                    div {
                        class: "hover:underline cursor-pointer",
                        onclick: move |_| {
                            followers_modal_tab.set(FollowersTab::Followers);
                            show_followers_modal.set(true);
                        },
                        span { class: "font-bold", "{followers_count.read()}" }
                        span { class: "text-muted-foreground ml-1", "Followers" }
                    }
                }
            }
        }
        ProfileBadgesSection { pubkey: pubkey.clone() }
        ProfileAttestationsSection { pubkey: pubkey.clone(), is_own_profile }
        ExternalIdentitiesSection { pubkey }
    }
}

#[component]
fn ProfileAttestationsSection(pubkey: String, is_own_profile: bool) -> Element {
    let mut proficiencies = use_signal(Vec::<u16>::new);
    let mut show_recommend = use_signal(|| false);
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();

    let pk_for_effect = pubkey.clone();
    use_effect(use_reactive(&pk_for_effect, move |pk| {
        spawn(async move {
            if let Ok(kinds) =
                crate::stores::social::attestation_store::fetch_proficiencies_for_pubkey(&pk).await
            {
                proficiencies.set(kinds);
            }
        });
    }));

    let kinds = proficiencies.read().clone();
    let can_recommend = has_signer && !is_own_profile;
    if kinds.is_empty() && !can_recommend {
        return rsx! {};
    }

    rsx! {
        div { class: "px-4 pb-3 flex flex-wrap items-center gap-2",
            if !kinds.is_empty() {
                span { class: "text-xs font-medium text-muted-foreground", "🛡 Attestor:" }
                for k in kinds {
                    span {
                        key: "prof-{k}",
                        class: "px-2 py-0.5 text-xs rounded-full bg-sky-500/15 text-sky-700 dark:text-sky-300 border border-sky-500/30 font-medium",
                        "Kind {k} ({crate::utils::route_for_kind::content_label_for_kind(k)})"
                    }
                }
            }
            if can_recommend {
                button {
                    r#type: "button",
                    class: "px-2.5 py-0.5 text-xs rounded-full border border-border hover:bg-accent transition",
                    onclick: move |_| show_recommend.set(true),
                    "🛡 Recommend as Attestor"
                }
            }
            Link {
                to: crate::routes::Route::Attestations {
                    author: Some(pubkey.clone()),
                },
                class: "text-xs text-primary hover:underline",
                "Attestations issued →"
            }
            if *show_recommend.read() {
                crate::components::attestations::RecommendAttestorModal {
                    target_pubkey_hex: pubkey.clone(),
                    on_close: move |_| show_recommend.set(false),
                }
            }
        }
    }
}
