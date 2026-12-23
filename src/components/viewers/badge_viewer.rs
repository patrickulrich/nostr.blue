//! Badge Detail Viewer (`BadgeViewer`).
//!
//! Emblem pedestal hero, verified Holders avatar grid (`fetch_badge_awardees`),
//! issuer Award (`BadgeAwardSheet`) & Edit CTAs, recipient Accept/Remove/Hide,
//! and zero raw emojis.
use crate::components::icons::{
    AlertTriangleIcon, AwardIcon, CheckCircleIcon, EditIcon, ShareNodesAlt2Icon,
};
use crate::components::viewers::ViewerHeader;
use crate::components::{BadgeAwardSheet, ClientInitializing, UserAvatar};
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::routes::Route;
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::nip58::{self, BadgeAward, BadgeDefinition};
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::time::format_relative_time;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::Timestamp;
use std::time::Duration;

#[component]
pub fn BadgeViewer(naddr: String) -> Element {
    let toast = consume_toast();
    let mut badge = use_signal(|| None::<BadgeDefinition>);
    let mut pending_award = use_signal(|| None::<BadgeAward>);
    let mut holders = use_signal(Vec::<(String, u64)>::new);
    let mut is_accepted = use_signal(|| false);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut processing = use_signal(|| false);
    let mut show_award_sheet = use_signal(|| false);
    let load_guard = use_stale_guard();
    let refresh_trigger = use_stale_guard();

    let is_authenticated = auth_store::is_authenticated();
    let user_pubkey = auth_store::get_pubkey();
    let user_pk_hex = user_pubkey
        .as_deref()
        .and_then(crate::utils::nips::nip19::parse_pubkey)
        .map(|p| p.to_hex())
        .unwrap_or_default();

    use_effect(use_reactive(&naddr, move |addr| {
        let _ = refresh_trigger.track();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let stamp = load_guard.bump();
        let pubkey = auth_store::get_pubkey();
        badge.set(None);
        pending_award.set(None);
        holders.set(Vec::new());
        is_accepted.set(false);
        loading.set(true);
        error.set(None);

        spawn(async move {
            match nip58::fetch_badge_definition(&addr).await {
                Ok(b) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    let coord = b.coordinate.clone();
                    badge.set(Some(b));
                    loading.set(false);

                    // Fetch verified holders + user's acceptance/pending state in parallel.
                    let holders_fut = nip58::fetch_badge_awardees(&coord, 100);
                    let user_fut = async {
                        if let Some(pk) = pubkey {
                            let (e, a) = futures::future::join(
                                nip58::fetch_profile_badges(&pk),
                                nip58::fetch_pending_badge_awards(&pk),
                            )
                            .await;
                            Some((e, a))
                        } else {
                            None
                        }
                    };
                    let (holders_res, user_res) = futures::future::join(holders_fut, user_fut).await;
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    if let Ok(list) = holders_res {
                        holders.set(list);
                    }
                    if let Some((entries_res, awards_res)) = user_res {
                        if let Ok(entries) = entries_res {
                            is_accepted.set(
                                entries.iter().any(|e| e.definition_coordinate == coord),
                            );
                        }
                        if let Ok(awards) = awards_res {
                            pending_award.set(
                                awards
                                    .into_iter()
                                    .find(|a| a.definition_coordinate == coord),
                            );
                        }
                    }
                }
                Err(e) => {
                    if !load_guard.is_stale(stamp) {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    let issuer_pubkey = badge
        .read()
        .as_ref()
        .map(|b| b.pubkey.clone())
        .unwrap_or_default();
    let issuer_profile = use_author_metadata(issuer_pubkey);
    let issuer_name = issuer_profile
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name);
    let issuer_pic = issuer_profile
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());

    if !*nostr_client::CLIENT_INITIALIZED.read() {
        return rsx! { ClientInitializing {} };
    }

    let badge_data = badge.read().clone();
    let holders_list = holders.read().clone();

    rsx! {
        div { class: "min-h-screen pb-mobile-shell sm:pb-safe-player",
            ViewerHeader {
                back_to: Some(Route::BadgesHome {}),
                title: badge_data
                    .as_ref()
                    .map(|b| b.get_display_name().to_string())
                    .unwrap_or_else(|| "Badge".to_string()),
            }
            if *loading.read() {
                div { class: "p-5 space-y-4",
                    div { class: "h-56 rounded-2xl bg-muted animate-pulse" }
                    div { class: "h-7 bg-muted rounded w-1/2 mx-auto animate-pulse" }
                    div { class: "h-4 bg-muted rounded w-3/4 mx-auto animate-pulse" }
                }
            } else if let Some(e) = error.read().as_ref() {
                div { class: "flex flex-col items-center justify-center py-20 px-6 text-center space-y-3",
                    div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                        AlertTriangleIcon { class: "w-7 h-7".to_string() }
                    }
                    p { class: "text-base font-semibold", "Failed to load badge" }
                    p { class: "text-xs text-muted-foreground max-w-sm", "{e}" }
                }
            } else if let Some(b) = badge_data {
                {
                    let is_issuer = !user_pk_hex.is_empty()
                        && user_pk_hex.eq_ignore_ascii_case(&b.pubkey)
                        && *nostr_client::HAS_SIGNER.read();
                    let issuer_display = issuer_name
                        .clone()
                        .unwrap_or_else(|| truncate_pubkey(&b.pubkey));
                    let created_ts = Timestamp::from(b.created_at);
                    let preview_holders = holders_list.iter().take(12).cloned().collect::<Vec<_>>();
                    let overflow_holders = holders_list.len().saturating_sub(preview_holders.len());
                    rsx! {
                        div { class: "p-4 space-y-5",
                            // Emblem pedestal hero
                            div { class: "relative rounded-3xl bg-gradient-to-br from-blue-500/12 via-card to-amber-500/10 border border-border/70 p-8 flex flex-col items-center text-center space-y-4 overflow-hidden",
                                div { class: "relative",
                                    div { class: "w-40 h-40 rounded-2xl bg-card/85 backdrop-blur-md border border-border/70 shadow-lg flex items-center justify-center p-3",
                                        if let Some(image) = b.get_image().filter(|u| is_valid_http_url(u)) {
                                            img {
                                                src: "{image}",
                                                alt: "{b.get_display_name()}",
                                                class: "w-full h-full object-contain",
                                            }
                                        } else {
                                            AwardIcon { class: "w-16 h-16 text-blue-500".to_string() }
                                        }
                                    }
                                    if *is_accepted.read() {
                                        div {
                                            class: "absolute -top-2 -right-2 w-8 h-8 rounded-full bg-emerald-500 text-white shadow-md flex items-center justify-center",
                                            title: "On your profile showcase",
                                            CheckCircleIcon { class: "w-5 h-5".to_string() }
                                        }
                                    }
                                }
                                div { class: "space-y-1.5 max-w-md",
                                    h2 { class: "text-2xl font-bold tracking-tight text-foreground", "{b.get_display_name()}" }
                                    if let Some(ref desc) = b.description {
                                        p { class: "text-sm text-muted-foreground leading-relaxed", "{desc}" }
                                    }
                                }
                            }

                            // Issuer Studio CTAs (Award & Edit)
                            if is_issuer {
                                div { class: "flex items-center gap-2.5",
                                    button {
                                        r#type: "button",
                                        class: "flex-1 inline-flex items-center justify-center gap-2 py-2.5 px-4 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-sm font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition cursor-pointer",
                                        onclick: move |_| show_award_sheet.set(true),
                                        AwardIcon { class: "w-4 h-4".to_string() }
                                        "Award Badge"
                                    }
                                    Link {
                                        to: Route::BadgeNew { edit: Some(b.naddr.clone()) },
                                        class: "inline-flex items-center gap-1.5 py-2.5 px-4 rounded-full border border-border hover:bg-accent text-sm font-medium transition",
                                        EditIcon { class: "w-4 h-4".to_string() }
                                        "Edit"
                                    }
                                }
                            }

                            // Metadata card
                            div { class: "rounded-2xl bg-card border border-border/60 divide-y divide-border/60 text-sm",
                                div { class: "px-4 py-3 flex items-center justify-between gap-2",
                                    span { class: "text-muted-foreground", "Issuer" }
                                    Link {
                                        to: Route::AddressViewer { address: profile_route_id(&b.pubkey) },
                                        class: "flex items-center gap-2 text-foreground hover:text-blue-500 font-medium transition",
                                        UserAvatar {
                                            picture: issuer_pic.clone(),
                                            name: issuer_display.clone(),
                                            class: "w-6 h-6 rounded-full".to_string(),
                                        }
                                        span { "{issuer_display}" }
                                    }
                                }
                                div { class: "px-4 py-3 flex items-center justify-between gap-2",
                                    span { class: "text-muted-foreground", "Created" }
                                    span { "{format_relative_time(created_ts)}" }
                                }
                                div { class: "px-4 py-3 flex items-center justify-between gap-2",
                                    span { class: "text-muted-foreground", "Badge ID" }
                                    span { class: "font-mono text-xs text-muted-foreground", "{b.id}" }
                                }
                            }

                            // Verified Holders Avatar Grid
                            div { class: "rounded-2xl bg-card border border-border/60 p-4 space-y-3",
                                div { class: "flex items-center justify-between",
                                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Verified Holders"
                                    }
                                    span { class: "text-xs font-semibold text-foreground tabular-nums",
                                        "{holders_list.len()}"
                                    }
                                }
                                if preview_holders.is_empty() {
                                    p { class: "text-xs text-muted-foreground",
                                        "No verified awards found on relays yet."
                                    }
                                } else {
                                    div { class: "flex flex-wrap items-center gap-2",
                                        for (pk, _) in preview_holders {
                                            {
                                                let prof = profiles::get_profile(&pk);
                                                let name = prof
                                                    .as_ref()
                                                    .and_then(profiles::display_name_or_name)
                                                    .unwrap_or_else(|| truncate_pubkey(&pk));
                                                let pic = prof.and_then(|m| m.picture);
                                                rsx! {
                                                    Link {
                                                        key: "h-{pk}",
                                                        to: Route::AddressViewer { address: profile_route_id(&pk) },
                                                        title: "{name}",
                                                        class: "inline-flex items-center gap-1.5 pl-1 pr-2.5 py-1 rounded-full bg-muted/60 hover:bg-accent border border-border/60 text-xs font-medium transition",
                                                        UserAvatar {
                                                            picture: pic,
                                                            name: name.clone(),
                                                            class: "w-5 h-5 rounded-full shrink-0".to_string(),
                                                        }
                                                        span { class: "max-w-[8rem] truncate", "{name}" }
                                                    }
                                                }
                                            }
                                        }
                                        if overflow_holders > 0 {
                                            span { class: "px-2.5 py-1 rounded-full bg-muted text-xs font-semibold text-muted-foreground",
                                                "+{overflow_holders} others"
                                            }
                                        }
                                    }
                                }
                            }

                            // Recipient Accept / Remove status
                            if is_authenticated {
                                div { class: "space-y-2.5",
                                    if *is_accepted.read() {
                                        div { class: "flex items-center justify-center gap-2 px-4 py-3 rounded-2xl bg-emerald-500/10 border border-emerald-500/25 text-emerald-600 dark:text-emerald-400 text-sm font-medium",
                                            CheckCircleIcon { class: "w-4 h-4".to_string() }
                                            "Displayed on your profile showcase"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "w-full py-2.5 px-4 rounded-full border border-destructive/60 text-destructive hover:bg-destructive/10 text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                            disabled: *processing.read(),
                                            onclick: {
                                                let coord = b.coordinate.clone();
                                                let toast_api = toast;
                                                move |_| {
                                                    processing.set(true);
                                                    let c = coord.clone();
                                                    spawn(async move {
                                                        match nip58::reject_badge(&c).await {
                                                            Ok(_) => {
                                                                is_accepted.set(false);
                                                                toast_api.success(
                                                                    "Removed from profile".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                );
                                                            }
                                                            Err(err) => {
                                                                toast_api.error(
                                                                    "Failed to remove badge".to_string(),
                                                                    ToastOptions::new().description(err).duration(Duration::from_secs(3)),
                                                                );
                                                            }
                                                        }
                                                        processing.set(false);
                                                    });
                                                }
                                            },
                                            if *processing.read() { "Removing..." } else { "Remove from Profile" }
                                        }
                                    } else if let Some(award) = pending_award.read().clone() {
                                        div { class: "rounded-2xl bg-blue-500/10 border border-blue-500/25 p-4 text-center space-y-1",
                                            div { class: "inline-flex items-center gap-1.5 text-sm font-semibold text-blue-600 dark:text-blue-400",
                                                AwardIcon { class: "w-4 h-4".to_string() }
                                                "You have been awarded this badge"
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                "Accept it to display on your profile showcase."
                                            }
                                        }
                                        div { class: "flex gap-2.5",
                                            button {
                                                r#type: "button",
                                                class: "flex-1 py-2.5 rounded-full border border-border hover:bg-accent text-xs font-semibold transition cursor-pointer",
                                                onclick: {
                                                    let aw_id = award.event_id.clone();
                                                    let pk_h = user_pk_hex.clone();
                                                    move |_| {
                                                        if !pk_h.is_empty() {
                                                            nip58::hide_pending_award(&pk_h, &aw_id);
                                                        }
                                                        pending_award.set(None);
                                                    }
                                                },
                                                "Dismiss"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "flex-1 py-2.5 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold shadow-sm hover:opacity-95 transition disabled:opacity-50 cursor-pointer",
                                                disabled: *processing.read(),
                                                onclick: {
                                                    let coord = b.coordinate.clone();
                                                    let ev_id = award.event_id.clone();
                                                    let toast_api = toast;
                                                    move |_| {
                                                        processing.set(true);
                                                        let c = coord.clone();
                                                        let e = ev_id.clone();
                                                        spawn(async move {
                                                            match nip58::accept_badge(&c, &e).await {
                                                                Ok(_) => {
                                                                    is_accepted.set(true);
                                                                    pending_award.set(None);
                                                                    toast_api.success(
                                                                        "Badge added to showcase".to_string(),
                                                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                                                    );
                                                                }
                                                                Err(err) => {
                                                                    toast_api.error(
                                                                        "Failed to accept badge".to_string(),
                                                                        ToastOptions::new().description(err).duration(Duration::from_secs(3)),
                                                                    );
                                                                }
                                                            }
                                                            processing.set(false);
                                                        });
                                                    }
                                                },
                                                if *processing.read() { "Accepting..." } else { "Accept Badge" }
                                            }
                                        }
                                    }
                                }
                            }

                            // Share button
                            button {
                                r#type: "button",
                                class: "w-full flex items-center justify-center gap-2 py-2.5 px-4 rounded-full border border-border hover:bg-accent text-xs font-semibold transition cursor-pointer",
                                onclick: {
                                    let naddr_copy = b.naddr.clone();
                                    let toast_api = toast;
                                    move |_| {
                                        let uri = format!("nostr:{naddr_copy}");
                                        spawn(async move {
                                            if crate::platform::clipboard::copy_to_clipboard(&uri).await.is_ok() {
                                                toast_api.success(
                                                    "Badge address copied".to_string(),
                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                );
                                            }
                                        });
                                    }
                                },
                                ShareNodesAlt2Icon { class: "w-4 h-4".to_string() }
                                "Copy Badge Address"
                            }
                        }

                        if *show_award_sheet.read() {
                            BadgeAwardSheet {
                                badge: b.clone(),
                                on_close: move |_| show_award_sheet.set(false),
                                on_awarded: Some(EventHandler::new(move |_| {
                                    let _ = refresh_trigger.bump();
                                })),
                            }
                        }
                    }
                }
            }
        }
    }
}
