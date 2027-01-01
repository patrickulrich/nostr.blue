//! Step 4 of `/welcome`: Find People via NIP-51 Follow Packs (`kind 39089`).

use std::collections::HashSet;

use dioxus::prelude::*;

use crate::components::icons::{ArrowLeftIcon, CheckIcon};
use crate::stores::onboarding::CURATED_PACK_CATEGORIES;
use crate::stores::social::packs_store;
use crate::stores::ui::i18n::tr;
use crate::stores::{nostr_client, profiles};

use super::state::{filter_starter_packs, WelcomeFlowState, WelcomeStep};

/// Step 4: Curated & live NIP-51 Follow Pack discovery, `naddr1...` paste,
/// expandable member preview, and single-batch follow publishing.
#[component]
pub(super) fn WelcomeFollowPacksStep(state: WelcomeFlowState) -> Element {
    let mut step = state.step;
    let mut packs = state.packs;
    let packs_loading = state.packs_loading;
    let mut active_category = state.active_category;
    let mut pack_search = state.pack_search;
    let mut naddr_input = state.naddr_input;
    let mut naddr_error = state.naddr_error;
    let mut expanded_pack = state.expanded_pack;
    let mut selected_follows = state.selected_follows;

    let mut follow_busy = use_signal(|| false);
    let mut follow_error = use_signal(|| Option::<String>::None);

    let filtered_packs = {
        let query = pack_search.read().clone();
        let cat_id = active_category.read().clone();
        let all = packs.read();
        filter_starter_packs(&all, &query, &cat_id)
    };
    let selected_count = selected_follows.read().len();

    rsx! {
        div { class: "rounded-2xl border border-border bg-card p-6 space-y-4",
            div { class: "space-y-1",
                h2 { class: "text-lg font-bold", "Find People with Follow Packs" }
                p { class: "text-xs text-muted-foreground",
                    "Pick starter packs or individual people below. We'll publish one single follow batch and warm up your Home feed immediately."
                }
            }

            // Category pills
            div { class: "flex flex-wrap gap-1.5",
                button {
                    r#type: "button",
                    class: if *active_category.read() == "all" {
                        "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
                    } else {
                        "px-3 py-1 text-xs rounded-full bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
                    },
                    onclick: move |_| active_category.set("all".to_string()),
                    "All Topics"
                }
                for cat in CURATED_PACK_CATEGORIES.iter() {
                    button {
                        key: "{cat.id}",
                        r#type: "button",
                        title: "{cat.description}",
                        class: if *active_category.read() == cat.id {
                            "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
                        } else {
                            "px-3 py-1 text-xs rounded-full bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
                        },
                        onclick: move |_| active_category.set(cat.id.to_string()),
                        "{cat.label}"
                    }
                }
            }

            // Search + paste naddr1...
            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                input {
                    class: "px-3 py-2 text-xs rounded-lg border border-border bg-background",
                    placeholder: "Filter packs by keyword...",
                    value: "{pack_search}",
                    oninput: move |evt| pack_search.set(evt.value()),
                }
                div { class: "flex gap-1.5",
                    input {
                        class: "flex-1 px-3 py-2 text-xs rounded-lg border border-border bg-background",
                        placeholder: "Paste pack naddr1...",
                        value: "{naddr_input}",
                        oninput: move |evt| naddr_input.set(evt.value()),
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-2 text-xs font-medium rounded-lg border border-border hover:bg-accent cursor-pointer",
                        onclick: move |_| {
                            let raw = naddr_input.peek().trim().to_string();
                            if raw.is_empty() {
                                return;
                            }
                            naddr_error.set(None);
                            spawn(async move {
                                match packs_store::fetch_pack_by_naddr(&raw).await {
                                    Ok(Some(pack)) => {
                                        let mut cur = packs.write();
                                        if !cur.iter().any(|p| p.naddr == pack.naddr) {
                                            cur.insert(0, pack);
                                        }
                                        naddr_input.set(String::new());
                                    }
                                    Ok(None) => naddr_error.set(Some("Pack not found on relays.".to_string())),
                                    Err(e) => naddr_error.set(Some(e)),
                                }
                            });
                        },
                        "Load"
                    }
                }
            }
            if let Some(err) = naddr_error.read().as_ref() {
                p { class: "text-xs text-destructive", "{err}" }
            }

            // Pack list
            if *packs_loading.read() {
                p { class: "text-xs text-muted-foreground py-6 text-center",
                    "Discovering starter packs from Nostr relays..."
                }
            } else if filtered_packs.is_empty() {
                div { class: "py-6 text-center space-y-1",
                    p { class: "text-sm font-medium", "No starter packs matched right now" }
                    p { class: "text-xs text-muted-foreground",
                        "Paste any NIP-51 Follow Pack naddr1... above, or continue and browse /packs anytime."
                    }
                }
            } else {
                div { class: "space-y-2.5 max-h-80 overflow-y-auto scrollbar-styled pr-1",
                    for pack in filtered_packs.iter() {
                        {
                            let pack_naddr = pack.naddr.clone();
                            let pack_members = pack.members.clone();
                            let member_count = pack_members.len();
                            let all_selected = !pack_members.is_empty()
                                && pack_members
                                    .iter()
                                    .all(|m| selected_follows.read().contains_key(&m.pubkey));
                            let is_expanded = expanded_pack.read().as_deref() == Some(pack_naddr.as_str());
                            let members_for_toggle = pack_members.clone();
                            let members_for_expand = pack_members.clone();
                            let naddr_for_expand = pack_naddr.clone();
                            rsx! {
                                div {
                                    key: "{pack_naddr}",
                                    class: "rounded-xl border border-border bg-background p-3.5 space-y-2",
                                    div { class: "flex items-start justify-between gap-3",
                                        div { class: "min-w-0",
                                            h3 { class: "text-sm font-semibold truncate", "{pack.name}" }
                                            if let Some(desc) = &pack.description {
                                                p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                                            }
                                            p { class: "text-[11px] text-muted-foreground mt-1",
                                                "{member_count} people"
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 text-xs rounded-lg border border-border hover:bg-accent cursor-pointer",
                                                onclick: move |_| {
                                                    if is_expanded {
                                                        expanded_pack.set(None);
                                                    } else {
                                                        expanded_pack.set(Some(naddr_for_expand.clone()));
                                                        for m in members_for_expand.iter().take(24) {
                                                            profiles::queue_profile_request(m.pubkey.clone());
                                                        }
                                                    }
                                                },
                                                if is_expanded { "Hide" } else { "Preview" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: if all_selected {
                                                    "inline-flex items-center gap-1 px-3 py-1 text-xs font-semibold rounded-lg bg-emerald-600 text-white cursor-pointer"
                                                } else {
                                                    "px-3 py-1 text-xs font-semibold rounded-lg bg-primary text-primary-foreground cursor-pointer"
                                                },
                                                onclick: move |_| {
                                                    let mut map = selected_follows.write();
                                                    if all_selected {
                                                        for m in &members_for_toggle {
                                                            map.remove(&m.pubkey);
                                                        }
                                                    } else {
                                                        for m in &members_for_toggle {
                                                            map.entry(m.pubkey.clone())
                                                                .or_insert_with(|| m.relay_hint.clone());
                                                        }
                                                    }
                                                },
                                                if all_selected {
                                                    CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Selected"
                                                } else {
                                                    "Select Pack"
                                                }
                                            }
                                        }
                                    }
                                    if is_expanded {
                                        div { class: "pt-2 border-t border-border/60 grid grid-cols-1 sm:grid-cols-2 gap-1.5 max-h-44 overflow-y-auto scrollbar-styled",
                                            for member in pack_members.iter() {
                                                {
                                                    let pk = member.pubkey.clone();
                                                    let hint = member.relay_hint.clone();
                                                    let checked = selected_follows.read().contains_key(&pk);
                                                    let display = profiles::get_cached_profile_tracked(&pk)
                                                        .map(|p| p.get_display_name())
                                                        .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&pk));
                                                    rsx! {
                                                        label {
                                                            key: "{pk}",
                                                            class: "flex items-center gap-2 px-2 py-1 rounded hover:bg-accent/40 text-xs cursor-pointer",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked,
                                                                onchange: move |evt| {
                                                                    let mut map = selected_follows.write();
                                                                    if evt.checked() {
                                                                        map.insert(pk.clone(), hint.clone());
                                                                    } else {
                                                                        map.remove(&pk);
                                                                    }
                                                                },
                                                            }
                                                            span { class: "truncate", "{display}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(err) = follow_error.read().as_ref() {
                p { class: "text-xs text-destructive", "{err}" }
            }

            div { class: "flex items-center justify-between pt-2",
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-3 py-2 text-xs rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                        onclick: move |_| step.set(WelcomeStep::FundsKey),
                        ArrowLeftIcon { class: "w-3.5 h-3.5".to_string() }
                        "{tr(\"common.back\")}"
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-2 text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                        onclick: move |_| step.set(WelcomeStep::FeatureHubs),
                        "{tr(\"welcome.skip_for_now\")}"
                    }
                }
                button {
                    r#type: "button",
                    "data-testid": "welcome-follows-continue-btn",
                    title: "{tr(\"common.next\")}",
                    class: "px-5 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                    disabled: *follow_busy.read(),
                    onclick: move |_| {
                        let targets: Vec<(String, Option<String>)> = selected_follows
                            .peek()
                            .iter()
                            .map(|(pk, hint)| (pk.clone(), hint.clone()))
                            .collect();
                        if targets.is_empty() {
                            step.set(WelcomeStep::FeatureHubs);
                            return;
                        }
                        follow_busy.set(true);
                        follow_error.set(None);
                        spawn(async move {
                            let pubkeys: HashSet<nostr::key::PublicKey> = targets
                                .iter()
                                .filter_map(|(pk, _)| nostr::key::PublicKey::parse(pk).ok())
                                .collect();
                            match nostr_client::follow_users_batch_with_hints(targets).await {
                                Ok(_) => {
                                    crate::platform::spawn::spawn_forever_catch_unwind(
                                        "welcome_warm_profiles",
                                        async move {
                                            let _ = profiles::fetch_profiles_batch_native(pubkeys).await;
                                        },
                                    );
                                    follow_busy.set(false);
                                    step.set(WelcomeStep::FeatureHubs);
                                }
                                Err(e) => {
                                    follow_error.set(Some(e));
                                    follow_busy.set(false);
                                }
                            }
                        });
                    },
                    if *follow_busy.read() {
                        "Following..."
                    } else if selected_count > 0 {
                        "Follow {selected_count} & Continue →"
                    } else {
                        "{tr(\"common.continue\")} →"
                    }
                }
            }
        }
    }
}
